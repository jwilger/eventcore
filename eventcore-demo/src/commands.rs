//! The bank's four commands, the state each folds from its streams, and the
//! refusals each can return.
//!
//! Every command derives `Command`, which generates its stream declarations
//! from the fields marked `#[stream]`, and implements `CommandLogic` with an
//! `apply` that folds one event into the state and a `handle` that checks the
//! rules and returns the events to record. The state types here serve the
//! commands' decisions only. The read model in `projections.rs` folds the same
//! events separately.

use eventcore::{Command, CommandError, CommandLogic, Event, NewEvents, StreamId};

use crate::domain::{AccountHolder, BankEvent, MoneyAmount};

// =============================================================================
// Business-rule errors
// =============================================================================

/// Why [`OpenAccount`] was refused.
///
/// Returned through `CommandError::BusinessRuleViolation`; downcast the boxed
/// error to this type to tell refusals apart.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenAccountError {
    /// The account's stream already holds an `AccountOpened` event.
    #[error("account-already-open")]
    AlreadyOpen,
}

impl From<OpenAccountError> for CommandError {
    fn from(error: OpenAccountError) -> Self {
        CommandError::BusinessRuleViolation(Box::new(error))
    }
}

/// Why [`Deposit`] was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DepositError {
    /// The account was never opened.
    #[error("account-not-open")]
    AccountNotOpen,
}

impl From<DepositError> for CommandError {
    fn from(error: DepositError) -> Self {
        CommandError::BusinessRuleViolation(Box::new(error))
    }
}

/// Why [`Withdraw`] was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WithdrawError {
    /// The account was never opened.
    #[error("account-not-open")]
    AccountNotOpen,
    /// The balance is lower than the amount asked for.
    #[error("insufficient-funds")]
    InsufficientFunds,
}

impl From<WithdrawError> for CommandError {
    fn from(error: WithdrawError) -> Self {
        CommandError::BusinessRuleViolation(Box::new(error))
    }
}

/// Why [`Transfer`] was refused.
///
/// The rules are checked in the order of the variants, and the first one
/// broken is reported.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    /// The source and destination are the same account.
    #[error("same-account-transfer")]
    SameAccount,
    /// The source account was never opened.
    #[error("source-account-not-open")]
    SourceNotOpen,
    /// The destination account was never opened.
    #[error("destination-account-not-open")]
    DestinationNotOpen,
    /// The source balance is lower than the amount.
    #[error("insufficient-funds")]
    InsufficientFunds,
}

impl From<TransferError> for CommandError {
    fn from(error: TransferError) -> Self {
        CommandError::BusinessRuleViolation(Box::new(error))
    }
}

// =============================================================================
// Write-model state
// =============================================================================

/// What a command knows about one account after folding its stream: whether
/// it is open, and its balance in cents.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AccountState {
    is_open: bool,
    balance_cents: u32,
}

impl AccountState {
    fn open(mut self) -> Self {
        self.is_open = true;
        self
    }

    fn credit(mut self, amount: MoneyAmount) -> Self {
        let cents: u32 = amount.into();
        self.balance_cents = self.balance_cents.saturating_add(cents);
        self
    }

    fn debit(mut self, amount: MoneyAmount) -> Self {
        let cents: u32 = amount.into();
        self.balance_cents = self.balance_cents.saturating_sub(cents);
        self
    }

    fn is_open(&self) -> bool {
        self.is_open
    }

    fn has_sufficient_funds(&self, amount: MoneyAmount) -> bool {
        let cents: u32 = amount.into();
        self.balance_cents >= cents
    }

    /// Folds one event into the account state.
    fn apply(self, event: &BankEvent) -> Self {
        match event {
            BankEvent::AccountOpened { .. } => self.open(),
            BankEvent::MoneyDeposited { amount, .. } => self.credit(*amount),
            BankEvent::MoneyWithdrawn { amount, .. } => self.debit(*amount),
        }
    }
}

/// What [`Transfer`] knows after folding both of its streams: the state of
/// the source account and of the destination account.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TransferState {
    source: AccountState,
    destination: AccountState,
}

// =============================================================================
// Commands
// =============================================================================

/// Opens an account in a stream of its own.
///
/// Records `AccountOpened`. Refused with [`OpenAccountError::AlreadyOpen`] if
/// the account is already open.
#[derive(Command)]
pub struct OpenAccount {
    /// The account to open, which is the stream the command reads and writes.
    #[stream]
    pub account_id: StreamId,
    /// The name the account is opened under.
    pub holder: AccountHolder,
}

impl CommandLogic for OpenAccount {
    type Event = BankEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State {
        state.apply(event)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        if state.is_open() {
            return Err(OpenAccountError::AlreadyOpen.into());
        }

        Ok(vec![BankEvent::AccountOpened {
            account_id: self.account_id.clone(),
            holder: self.holder.clone(),
        }]
        .into())
    }
}

/// Pays money into an account.
///
/// Records `MoneyDeposited`. Refused with [`DepositError::AccountNotOpen`] if
/// the account was never opened.
#[derive(Command)]
pub struct Deposit {
    /// The account to pay into, which is the stream the command reads and writes.
    #[stream]
    pub account_id: StreamId,
    /// The amount to deposit.
    pub amount: MoneyAmount,
}

impl CommandLogic for Deposit {
    type Event = BankEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State {
        state.apply(event)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        if !state.is_open() {
            return Err(DepositError::AccountNotOpen.into());
        }

        Ok(vec![BankEvent::MoneyDeposited {
            account_id: self.account_id.clone(),
            amount: self.amount,
        }]
        .into())
    }
}

/// Takes money out of an account.
///
/// Records `MoneyWithdrawn`. Refused with [`WithdrawError`] if the account
/// was never opened or its balance is lower than the amount.
#[derive(Command)]
pub struct Withdraw {
    /// The account to take from, which is the stream the command reads and writes.
    #[stream]
    pub account_id: StreamId,
    /// The amount to withdraw.
    pub amount: MoneyAmount,
}

impl CommandLogic for Withdraw {
    type Event = BankEvent;
    type State = AccountState;

    fn apply(&self, state: Self::State, event: &Self::Event) -> Self::State {
        state.apply(event)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        if !state.is_open() {
            return Err(WithdrawError::AccountNotOpen.into());
        }
        if !state.has_sufficient_funds(self.amount) {
            return Err(WithdrawError::InsufficientFunds.into());
        }

        Ok(vec![BankEvent::MoneyWithdrawn {
            account_id: self.account_id.clone(),
            amount: self.amount,
        }]
        .into())
    }
}

/// Moves money from one account to another in a single atomic write.
///
/// Both fields marked `#[stream]` are in the command's consistency boundary.
/// `execute` reads both accounts' streams, `apply` sorts each event into the
/// source or destination state by its stream ID, and `handle` returns a
/// `MoneyWithdrawn` for the source and a `MoneyDeposited` for the
/// destination. The store appends both events or neither, and only if neither
/// stream has changed since it was read. Otherwise `execute` reads both
/// again and decides afresh, so two transfers that race cannot overdraw the
/// source.
///
/// Refused with [`TransferError`] if the accounts are the same, either was
/// never opened, or the source balance is lower than the amount.
#[derive(Command)]
pub struct Transfer {
    /// The source account, whose stream receives the `MoneyWithdrawn` event.
    #[stream]
    pub from: StreamId,
    /// The destination account, whose stream receives the `MoneyDeposited` event.
    #[stream]
    pub to: StreamId,
    /// The amount to move.
    pub amount: MoneyAmount,
}

impl CommandLogic for Transfer {
    type Event = BankEvent;
    type State = TransferState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        if event.stream_id() == &self.from {
            state.source = state.source.apply(event);
        }
        if event.stream_id() == &self.to {
            state.destination = state.destination.apply(event);
        }
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        if self.from == self.to {
            return Err(TransferError::SameAccount.into());
        }
        if !state.source.is_open() {
            return Err(TransferError::SourceNotOpen.into());
        }
        if !state.destination.is_open() {
            return Err(TransferError::DestinationNotOpen.into());
        }
        if !state.source.has_sufficient_funds(self.amount) {
            return Err(TransferError::InsufficientFunds.into());
        }

        Ok(vec![
            BankEvent::MoneyWithdrawn {
                account_id: self.from.clone(),
                amount: self.amount,
            },
            BankEvent::MoneyDeposited {
                account_id: self.to.clone(),
                amount: self.amount,
            },
        ]
        .into())
    }
}
