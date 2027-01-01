//! A uniqueness rule across members: one membership for each email address.
//!
//! The tutorial's library has no such rule. This module is a cut-down library
//! with the one event it needs, `EmailClaimed`, added.

use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, collect_events,
    execute, require,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::EventStore;
use serde::{Deserialize, Serialize};

use crate::library::member_stream;
use crate::support::RacingStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum LibraryEvent {
    MemberJoined { member: StreamId, name: String },
    EmailClaimed { email: StreamId, member: StreamId },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            LibraryEvent::MemberJoined { member, .. } => member,
            LibraryEvent::EmailClaimed { email, .. } => email,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum LibraryError {
    #[error("already a member")]
    AlreadyAMember,
    #[error("this email address already belongs to a member")]
    EmailAlreadyClaimed,
}

impl From<LibraryError> for CommandError {
    fn from(error: LibraryError) -> Self {
        CommandError::business_rule_violated(error)
    }
}

// ANCHOR: unique_email
/// The stream that stands for one email address. Two spellings of an address
/// are two streams, so every caller must normalize through this function.
fn email_stream(address: &str) -> StreamId {
    let normalized = address.trim().to_lowercase();
    StreamId::try_new(format!("email-{normalized}")).expect("a valid email address")
}

/// Enroll a member under an email address no other member has.
#[derive(Command)]
struct JoinLibrary {
    #[stream]
    member: StreamId,
    #[stream]
    email: StreamId,
    name: String,
}

#[derive(Debug, Default)]
struct JoinState {
    already_joined: bool,
    email_claimed: bool,
}

impl CommandLogic for JoinLibrary {
    type Event = LibraryEvent;
    type State = JoinState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::MemberJoined { .. } => state.already_joined = true,
            LibraryEvent::EmailClaimed { .. } => state.email_claimed = true,
        }
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!state.already_joined, LibraryError::AlreadyAMember);
        require!(!state.email_claimed, LibraryError::EmailAlreadyClaimed);

        Ok(vec![
            LibraryEvent::MemberJoined {
                member: self.member.clone(),
                name: self.name.clone(),
            },
            LibraryEvent::EmailClaimed {
                email: self.email.clone(),
                member: self.member.clone(),
            },
        ]
        .into())
    }
}
// ANCHOR_END: unique_email

fn join(member_number: &str, name: &str, address: &str) -> JoinLibrary {
    JoinLibrary {
        member: member_stream(member_number),
        email: email_stream(address),
        name: name.to_string(),
    }
}

fn refusal(outcome: Result<eventcore::ExecutionResponse, CommandError>) -> Option<LibraryError> {
    match outcome {
        Err(CommandError::BusinessRuleViolation(source)) => {
            source.downcast_ref::<LibraryError>().cloned()
        }
        _ => None,
    }
}

#[tokio::test]
async fn an_email_address_belongs_to_one_member() {
    // Given: Ada joined with her address
    let store = InMemoryEventStore::new();
    let ada = execute(
        &store,
        join("12", "Ada", "ada@example.org"),
        RetryPolicy::new(),
    )
    .await;
    assert!(ada.is_ok());

    // When: another member number is enrolled under the same address, spelled
    // differently
    let second = execute(
        &store,
        join("30", "Grace", " Ada@Example.org"),
        RetryPolicy::new(),
    )
    .await;

    // Then: the command is refused
    assert_eq!(refusal(second), Some(LibraryError::EmailAlreadyClaimed));
}

#[tokio::test]
async fn joining_twice_is_refused_before_the_email_rule() {
    // Given: Ada joined
    let store = InMemoryEventStore::new();
    let first = execute(
        &store,
        join("12", "Ada", "ada@example.org"),
        RetryPolicy::new(),
    )
    .await;
    assert!(first.is_ok());

    // When: the same member number joins again
    let again = execute(
        &store,
        join("12", "Ada", "ada@example.org"),
        RetryPolicy::new(),
    )
    .await;

    // Then: the command is refused as a repeat
    assert_eq!(refusal(again), Some(LibraryError::AlreadyAMember));
}

// ANCHOR: unique_email_race
#[tokio::test]
async fn two_desks_cannot_give_one_address_to_two_members() {
    // Given: nobody has joined, so the address's stream does not exist yet
    let store = InMemoryEventStore::new();

    // When: desk A enrolls member 12, and between its read and its append
    // desk B enrolls member 30 under the same address
    let desk_b = async {
        let joined = execute(
            &store,
            join("30", "Grace", "ada@example.org"),
            RetryPolicy::new(),
        )
        .await;
        assert!(joined.is_ok(), "desk B finds the address free");
    };
    let racing = RacingStore::new(&store, desk_b);
    let desk_a = execute(
        &racing,
        join("12", "Ada", "ada@example.org"),
        RetryPolicy::new(),
    )
    .await;

    // Then: desk A expected the address's stream at version 0 and found an
    // event there, so it ran again and was refused
    assert_eq!(refusal(desk_a), Some(LibraryError::EmailAlreadyClaimed));
    let claims = store
        .read_stream::<LibraryEvent>(email_stream("ada@example.org"))
        .await
        .expect("the stream opens");
    let claims = collect_events(claims).await.expect("every event decodes");
    assert_eq!(
        claims,
        vec![LibraryEvent::EmailClaimed {
            email: email_stream("ada@example.org"),
            member: member_stream("30"),
        }]
    );
}
// ANCHOR_END: unique_email_race
