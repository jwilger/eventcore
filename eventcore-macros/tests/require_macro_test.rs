use eventcore::{
    Command, CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations,
    StreamId, require,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AccountEvent {
    stream_id: StreamId,
}

impl Event for AccountEvent {
    fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    fn event_type_name() -> &'static str {
        "AccountEvent"
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AccountState {
    available_funds: u64,
}

fn account_stream() -> StreamId {
    StreamId::try_new("accounts::primary".to_string()).expect("static stream id should be valid")
}

#[derive(Command)]
struct LiteralWithdrawCommand {
    #[stream]
    account_id: StreamId,
    amount: u64,
}

impl CommandLogic for LiteralWithdrawCommand {
    type Event = AccountEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(state.available_funds >= self.amount, "insufficient funds");

        Ok(NewEvents::default())
    }
}

#[derive(Command)]
struct FormattedWithdrawCommand {
    #[stream]
    account_id: StreamId,
    amount: u64,
}

impl CommandLogic for FormattedWithdrawCommand {
    type Event = AccountEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(
            state.available_funds >= self.amount,
            "Insufficient: have {}, need {}",
            state.available_funds,
            self.amount
        );

        Ok(NewEvents::default())
    }
}

struct ManualWithdrawCommand {
    account_id: StreamId,
    amount: u64,
}

impl CommandStreams for ManualWithdrawCommand {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(self.account_id.clone())
    }
}

impl CommandLogic for ManualWithdrawCommand {
    type Event = AccountEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        if state.available_funds < self.amount {
            return Err(CommandError::from("insufficient funds"));
        }

        Ok(NewEvents::default())
    }
}

#[test]
fn developer_validates_simple_condition_with_command() {
    // Given: developer reconstructs an account state with enough funds to cover the withdrawal.
    let account_id = account_stream();
    let command = LiteralWithdrawCommand {
        account_id,
        amount: 25,
    };
    let state = AccountState {
        available_funds: 25,
    };

    // When: the literal `require!`-based command handles the request using the reconstructed state.
    let result = command.handle(state);

    // Then: command execution succeeds because the guard condition passes.
    assert!(
        result.is_ok(),
        "require! should allow execution when funds cover the withdrawal"
    );
}

#[test]
fn developer_formats_error_messages_inside_command_logic() {
    // Given: developer reconstructs state showing fewer funds than the requested withdrawal.
    let command = FormattedWithdrawCommand {
        account_id: account_stream(),
        amount: 75,
    };
    let state = AccountState {
        available_funds: 25,
    };

    // When: the formatted `require!` guard runs during command handling.
    let result = command.handle(state);

    // Then: the macro returns a business rule violation that preserves the formatted message.
    assert!(
        matches!(
            result,
            Err(CommandError::BusinessRuleViolation(ref err))
                if err.to_string() == "Insufficient: have 25, need 75"
        ),
        "require! should propagate formatted error messages for developers"
    );
}

#[test]
fn a_literal_without_extra_arguments_captures_values_and_escapes_braces() {
    // Given a literal with inline arguments and a trailing comma
    fn check(balance: u64) -> Result<(), CommandError> {
        require!(balance > 10, "have {balance:03} {{available}}",);
        Ok(())
    }

    // When the rule refuses, then it formats the message just like format!.
    assert_eq!(check(1).unwrap_err().to_string(), "have 001 {available}");
}

#[test]
fn named_and_positional_arguments_are_only_evaluated_on_refusal() {
    // Given a format string with positional, inline and named arguments
    let calls = std::cell::Cell::new(0);
    let check = |balance: u64| -> Result<(), CommandError> {
        require!(
            balance >= 10,
            "{}: have {balance}, need {min}",
            "funds",
            min = {
                calls.set(calls.get() + 1);
                10
            },
        );
        Ok(())
    };

    // When the first check succeeds and the second refuses
    check(10).unwrap();
    assert_eq!(calls.get(), 0);
    let error = check(2).unwrap_err();

    // Then formatting happens exactly once, including the named argument.
    assert_eq!(calls.get(), 1);
    assert_eq!(error.to_string(), "funds: have 2, need 10");
}

#[test]
fn an_expression_is_not_treated_as_a_format_string() {
    // Given a message already constructed by the caller
    fn check(message: &str) -> Result<(), CommandError> {
        require!(false, message,);
        Ok(())
    }

    // When the rule refuses, then braces in that message are just text.
    assert_eq!(
        check("have {balance}").unwrap_err().to_string(),
        "have {balance}"
    );
}

#[test]
fn developer_migrates_manual_validation_to_require_without_behavior_changes() {
    // Given: developer maintains both manual and macro-backed commands referencing the same stream.
    let withdrawal_amount = 50u64;
    let manual_command = ManualWithdrawCommand {
        account_id: account_stream(),
        amount: withdrawal_amount,
    };
    let literal_command = LiteralWithdrawCommand {
        account_id: account_stream(),
        amount: withdrawal_amount,
    };

    // When: both command styles handle insufficient and sufficient balance states for regression.
    let insufficient_state = AccountState {
        available_funds: 25,
    };
    let sufficient_state = AccountState {
        available_funds: 75,
    };
    let manual_fail = manual_command.handle(insufficient_state);
    let macro_fail = literal_command.handle(insufficient_state);
    let manual_success = manual_command.handle(sufficient_state);
    let macro_success = literal_command.handle(sufficient_state);

    // Then: migration keeps error messaging and success behavior identical.
    let failure_behavior_identical = match (&manual_fail, &macro_fail) {
        (
            Err(CommandError::BusinessRuleViolation(manual_err)),
            Err(CommandError::BusinessRuleViolation(macro_err)),
        ) => {
            manual_err.to_string() == "insufficient funds"
                && macro_err.to_string() == "insufficient funds"
        }
        _ => false,
    };
    let success_behavior_identical = manual_success.is_ok() && macro_success.is_ok();

    assert!(
        failure_behavior_identical && success_behavior_identical,
        "require! migration should not change error text or successful validation outcomes",
    );
}

// --- Typed error support (#327) ---

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum WithdrawError {
    #[error("insufficient-funds")]
    InsufficientFunds,
}

impl From<WithdrawError> for CommandError {
    fn from(e: WithdrawError) -> Self {
        CommandError::BusinessRuleViolation(Box::new(e))
    }
}

#[derive(Command)]
struct TypedWithdrawCommand {
    #[stream]
    account_id: StreamId,
    amount: u64,
}

impl CommandLogic for TypedWithdrawCommand {
    type Event = AccountEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, _event: &Self::Event) -> Self::State {
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(
            state.available_funds >= self.amount,
            WithdrawError::InsufficientFunds
        );

        Ok(NewEvents::default())
    }
}

#[test]
fn developer_uses_typed_error_with_require_macro() {
    // Given: developer reconstructs state showing fewer funds than the requested withdrawal.
    let command = TypedWithdrawCommand {
        account_id: account_stream(),
        amount: 75,
    };
    let state = AccountState {
        available_funds: 25,
    };

    // When: the typed `require!` guard runs during command handling.
    let result = command.handle(state);

    // Then: the macro returns a business rule violation using the typed error's Display impl.
    match result {
        Err(CommandError::BusinessRuleViolation(ref err)) => {
            assert_eq!(
                err.to_string(),
                "insufficient-funds",
                "require! should convert typed error via Into<CommandError>"
            );
        }
        Err(other) => panic!("require! should produce BusinessRuleViolation, got: {other}"),
        Ok(_) => panic!("require! should have rejected insufficient funds"),
    }
}

#[test]
fn developer_typed_error_allows_passing_condition() {
    // Given: developer reconstructs state with sufficient funds.
    let command = TypedWithdrawCommand {
        account_id: account_stream(),
        amount: 25,
    };
    let state = AccountState {
        available_funds: 100,
    };

    // When: the typed `require!` guard runs during command handling.
    let result = command.handle(state);

    // Then: command execution succeeds because the guard condition passes.
    assert!(
        result.is_ok(),
        "require! with typed error should allow execution when condition is satisfied"
    );
}
