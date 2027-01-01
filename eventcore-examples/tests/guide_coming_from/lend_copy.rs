//! The "lend a copy" slice: one command, its state, its decision, its tests.

use chrono::NaiveDate;
use eventcore::{
    Command, CommandError, CommandLogic, NewEvents, RetryPolicy, StreamId, collect_events, execute,
    require,
};
use eventcore_memory::InMemoryEventStore;
use eventcore_testing::TestScenario;
use eventcore_types::EventStore;

use crate::library::{
    CopyStatus, HoldQueue, LOAN_LIMIT, LOAN_PERIOD, LibraryError, LibraryEvent, acquired,
    copy_stream, date, joined, member_stream,
};
use crate::support::{RacingStore, given};

// ANCHOR: command
/// When: the desk lends one copy to one member. The two `#[stream]` fields are
/// the consistency boundary. `today` is input: the decision never reads a
/// clock.
#[derive(Command)]
pub(crate) struct LendCopy {
    #[stream]
    pub(crate) copy: StreamId,
    #[stream]
    pub(crate) member: StreamId,
    pub(crate) today: NaiveDate,
}
// ANCHOR_END: command

// ANCHOR: state
/// What lending needs to know, drawn from the copy's history and the member's.
#[derive(Debug, Default)]
pub(crate) struct LendingState {
    copy: CopyStatus,
    holds: HoldQueue,
    is_member: bool,
    open_loans: usize,
}
// ANCHOR_END: state

// ANCHOR: logic
impl CommandLogic for LendCopy {
    type Event = LibraryEvent;
    type State = LendingState;

    /// Given: fold one event, from either stream, into the state.
    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::MemberJoined { .. } => state.is_member = true,
            LibraryEvent::LoanOpened { .. } => state.open_loans += 1,
            LibraryEvent::LoanClosed { .. } => {
                state.open_loans = state.open_loans.saturating_sub(1);
            }
            _ => {}
        }
        state.copy = state.copy.apply(event);
        state.holds = state.holds.apply(event);
        state
    }

    /// Then: refuse, or record one fact in each stream.
    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.is_member, LibraryError::NotAMember);
        // A copy on the shelf is spoken for by the member whose hold is next,
        // whether or not the reservation has been recorded yet.
        let spoken_for = match &state.copy {
            CopyStatus::OnShelf => state.holds.next(),
            CopyStatus::Reserved { member } => Some(member),
            CopyStatus::Unknown | CopyStatus::Out { .. } => {
                return Err(LibraryError::CopyNotOnShelf.into());
            }
        };
        require!(
            spoken_for.is_none_or(|member| member == &self.member),
            LibraryError::CopyReservedForAnotherMember
        );
        require!(
            state.open_loans < LOAN_LIMIT,
            LibraryError::LoanLimitReached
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
// ANCHOR_END: logic

/// Lend a copy on 2 March 2026, so that it is due on 23 March.
pub(crate) fn lend(barcode: &str, member_number: &str) -> LendCopy {
    LendCopy {
        copy: copy_stream(barcode),
        member: member_stream(member_number),
        today: date(2026, 3, 2),
    }
}

fn loan_opened(member_number: &str, barcode: &str) -> LibraryEvent {
    LibraryEvent::LoanOpened {
        member: member_stream(member_number),
        copy: copy_stream(barcode),
        due: date(2026, 3, 23),
    }
}

// ANCHOR: scenario_accepts
#[tokio::test]
async fn lends_a_copy_that_is_on_the_shelf() {
    // Given: copy 7 is on the shelf and member 12 has joined
    let history = vec![acquired("7", "Dune"), joined("12", "Ada")];
    let scenario = TestScenario::new()
        .given_events(copy_stream("7"), vec![history[0].clone()])
        .await
        .given_events(member_stream("12"), vec![history[1].clone()])
        .await;

    // When: the desk lends the copy to the member on 2 March
    let result = scenario
        .when(LendCopy {
            copy: copy_stream("7"),
            member: member_stream("12"),
            today: date(2026, 3, 2),
        })
        .await;

    // Then: both facts are recorded, due 21 days later. `then_events` compares
    // with everything in the store, so the expected list is Given plus Then.
    let then = vec![
        LibraryEvent::CopyLent {
            copy: copy_stream("7"),
            member: member_stream("12"),
            due: date(2026, 3, 23),
        },
        LibraryEvent::LoanOpened {
            member: member_stream("12"),
            copy: copy_stream("7"),
            due: date(2026, 3, 23),
        },
    ];
    let _ = result.succeeded().then_events([history, then].concat());
}
// ANCHOR_END: scenario_accepts

// ANCHOR: scenario_refuses
#[tokio::test]
async fn refuses_a_fourth_loan() {
    // Given: copy 7 is on the shelf and member 12 has three open loans
    let scenario = TestScenario::new()
        .given_events(copy_stream("7"), vec![acquired("7", "Dune")])
        .await
        .given_events(
            member_stream("12"),
            vec![
                joined("12", "Ada"),
                loan_opened("12", "1"),
                loan_opened("12", "2"),
                loan_opened("12", "3"),
            ],
        )
        .await;

    // When: the desk tries to lend a fourth copy
    let result = scenario.when(lend("7", "12")).await;

    // Then: the command is refused and the five Given events are all there is
    let _ = result
        .failed_with(LibraryError::LoanLimitReached)
        .then_event_count(5);
}
// ANCHOR_END: scenario_refuses

#[tokio::test]
async fn a_closed_loan_frees_a_place() {
    // Given: three loans were opened and one of them has been closed
    let scenario = TestScenario::new()
        .given_events(copy_stream("7"), vec![acquired("7", "Dune")])
        .await
        .given_events(
            member_stream("12"),
            vec![
                joined("12", "Ada"),
                loan_opened("12", "1"),
                loan_opened("12", "2"),
                loan_opened("12", "3"),
                LibraryEvent::LoanClosed {
                    member: member_stream("12"),
                    copy: copy_stream("2"),
                },
            ],
        )
        .await;

    // When: the desk lends another copy
    let result = scenario.when(lend("7", "12")).await;

    // Then: the loan is recorded
    let _ = result.succeeded().then_event_count(8);
}

#[tokio::test]
async fn a_copy_the_library_never_acquired_cannot_be_lent() {
    // Given: a member, and a barcode with no history
    let scenario = TestScenario::new()
        .given_events(member_stream("12"), vec![joined("12", "Ada")])
        .await;

    // When: the desk tries to lend that barcode
    let result = scenario.when(lend("999", "12")).await;

    // Then: the default state, `CopyStatus::Unknown`, refuses it
    let _ = result
        .failed_with(LibraryError::CopyNotOnShelf)
        .then_event_count(1);
}

#[tokio::test]
async fn only_a_member_can_borrow() {
    // Given: a copy on the shelf and a member number nobody joined under
    let scenario = TestScenario::new()
        .given_events(copy_stream("7"), vec![acquired("7", "Dune")])
        .await;

    // When: the desk tries to lend to that number
    let result = scenario.when(lend("7", "12")).await;

    // Then: the command is refused
    let _ = result
        .failed_with(LibraryError::NotAMember)
        .then_event_count(1);
}

#[tokio::test]
async fn a_reserved_copy_goes_only_to_the_member_it_is_held_for() {
    let copy_history = vec![
        acquired("7", "Dune"),
        LibraryEvent::HoldPlaced {
            copy: copy_stream("7"),
            member: member_stream("30"),
        },
        LibraryEvent::CopyReserved {
            copy: copy_stream("7"),
            member: member_stream("30"),
        },
    ];

    // Given: the copy is reserved for Grace
    // When: Ada asks for it
    let refused = TestScenario::new()
        .given_events(copy_stream("7"), copy_history.clone())
        .await
        .given_events(member_stream("12"), vec![joined("12", "Ada")])
        .await
        .when(lend("7", "12"))
        .await;

    // Then: the command is refused
    let _ = refused
        .failed_with(LibraryError::CopyReservedForAnotherMember)
        .then_event_count(4);

    // When: Grace asks for it
    let lent = TestScenario::new()
        .given_events(copy_stream("7"), copy_history)
        .await
        .given_events(member_stream("30"), vec![joined("30", "Grace")])
        .await
        .when(lend("7", "30"))
        .await;

    // Then: the loan is recorded
    let _ = lent.succeeded().then_event_count(6);
}

#[tokio::test]
async fn a_waiting_hold_speaks_for_the_copy_before_it_is_reserved() {
    // Given: the copy is on the shelf, Grace's hold is next in line, and no
    // reservation has been recorded yet
    let scenario = TestScenario::new()
        .given_events(
            copy_stream("7"),
            vec![
                acquired("7", "Dune"),
                LibraryEvent::HoldPlaced {
                    copy: copy_stream("7"),
                    member: member_stream("30"),
                },
            ],
        )
        .await
        .given_events(member_stream("12"), vec![joined("12", "Ada")])
        .await;

    // When: Ada asks for it
    let result = scenario.when(lend("7", "12")).await;

    // Then: the command is refused
    let _ = result
        .failed_with(LibraryError::CopyReservedForAnotherMember)
        .then_event_count(3);
}

// ANCHOR: two_desks
#[tokio::test]
async fn two_desks_cannot_take_a_member_past_the_limit() {
    // Given: member 12 has two open loans, and copies 8 and 9 are on the shelf
    let store = InMemoryEventStore::new();
    given(
        &store,
        vec![
            joined("12", "Ada"),
            loan_opened("12", "1"),
            loan_opened("12", "2"),
            acquired("8", "Emma"),
            acquired("9", "Ulysses"),
        ],
    )
    .await;

    // When: desk A lends copy 8, and after it has read both of its streams
    // and before it appends, desk B lends copy 9 to the same member
    let desk_b = async {
        let lent = execute(&store, lend("9", "12"), RetryPolicy::new()).await;
        assert!(lent.is_ok(), "desk B finds two open loans and lends");
    };
    let racing = RacingStore::new(&store, desk_b);
    let desk_a = execute(&racing, lend("8", "12"), RetryPolicy::new()).await;

    // Then: desk A's append is turned away although the two desks wrote to
    // different copy streams, and its second attempt finds three open loans
    let Err(CommandError::BusinessRuleViolation(refusal)) = desk_a else {
        panic!("desk A should have been refused");
    };
    assert_eq!(
        refusal.downcast_ref::<LibraryError>(),
        Some(&LibraryError::LoanLimitReached)
    );
    let copy_8 = store
        .read_stream::<LibraryEvent>(copy_stream("8"))
        .await
        .expect("the stream opens");
    let copy_8 = collect_events(copy_8).await.expect("every event decodes");
    assert_eq!(copy_8, vec![acquired("8", "Emma")]);
}
// ANCHOR_END: two_desks
