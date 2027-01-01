//! The bank's read model and the projector that maintains it.
//!
//! The fold here is separate from the one the commands use for their
//! decisions in `commands.rs`. Both read the same events, for different
//! purposes, and can change independently.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use eventcore::{Projector, StreamId, StreamPosition};

use crate::domain::{AccountHolder, BankEvent, MoneyAmount};

/// One line of the transaction log: an account opening or a movement of
/// money.
///
/// A transfer appears as two entries, a withdrawal from the source and a
/// deposit to the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransactionEntry {
    /// An account was opened.
    Opened {
        /// The Stream ID of the opened account.
        account_id: StreamId,
        /// The name the account was opened under.
        holder: AccountHolder,
    },
    /// Money was paid into an account.
    Deposited {
        /// The Stream ID of the account that received the money.
        account_id: StreamId,
        /// The amount paid in.
        amount: MoneyAmount,
    },
    /// Money was taken out of an account.
    Withdrawn {
        /// The Stream ID of the account the money left.
        account_id: StreamId,
        /// The amount taken out.
        amount: MoneyAmount,
    },
}

/// The read model: a balance and a holder for each account, and a log of
/// every event in the order it was delivered.
///
/// A `TransactionHistory` starts empty and is filled by
/// [`TransactionHistoryProjector`]. It lives in memory and is rebuilt from
/// nothing in each process.
#[derive(Debug, Default, Clone)]
pub struct TransactionHistory {
    balances: HashMap<StreamId, i64>,
    holders: HashMap<StreamId, AccountHolder>,
    log: Vec<TransactionEntry>,
}

impl TransactionHistory {
    /// Folds one event into the read model.
    fn record(&mut self, event: BankEvent) {
        match event {
            BankEvent::AccountOpened { account_id, holder } => {
                let _ = self.balances.entry(account_id.clone()).or_insert(0);
                let _ = self.holders.insert(account_id.clone(), holder.clone());
                self.log
                    .push(TransactionEntry::Opened { account_id, holder });
            }
            BankEvent::MoneyDeposited { account_id, amount } => {
                let entry = self.balances.entry(account_id.clone()).or_insert(0);
                *entry += i64::from(amount);
                self.log
                    .push(TransactionEntry::Deposited { account_id, amount });
            }
            BankEvent::MoneyWithdrawn { account_id, amount } => {
                let entry = self.balances.entry(account_id.clone()).or_insert(0);
                *entry -= i64::from(amount);
                self.log
                    .push(TransactionEntry::Withdrawn { account_id, amount });
            }
        }
    }

    /// Returns the balance of an account, or `None` if there is nothing to
    /// report.
    ///
    /// `None` covers both an account this read model has not seen and an
    /// account whose balance is zero, because [`MoneyAmount`] cannot be zero.
    /// Use [`holder_of`](Self::holder_of) to tell the two apart.
    pub fn balance_of(&self, account_id: &StreamId) -> Option<MoneyAmount> {
        let cents = *self.balances.get(account_id)?;
        if cents <= 0 {
            return None;
        }
        u32::try_from(cents)
            .ok()
            .and_then(|c| MoneyAmount::try_new(c).ok())
    }

    /// Returns the holder of an account, or `None` if no `AccountOpened` event
    /// for it has been delivered.
    pub fn holder_of(&self, account_id: &StreamId) -> Option<&AccountHolder> {
        self.holders.get(account_id)
    }

    /// Returns the sum of all balances, in cents.
    ///
    /// A transfer leaves this unchanged, which the tests use to show that
    /// money is neither created nor lost.
    pub fn total_balance(&self) -> i64 {
        self.balances.values().copied().sum()
    }

    /// Returns the Stream IDs of all accounts seen so far, in no particular
    /// order.
    pub fn account_ids(&self) -> impl Iterator<Item = &StreamId> {
        self.balances.keys()
    }

    /// Returns the transaction log, in the order the events were delivered.
    pub fn entries(&self) -> &[TransactionEntry] {
        &self.log
    }
}

/// A `Projector` that folds every [`BankEvent`] into a shared
/// [`TransactionHistory`].
///
/// The caller keeps a clone of the `Arc` and reads the history after
/// `run_projection` returns. The projector's name is
/// `bank-transaction-history`, and the store keeps its checkpoint under that
/// name. A fresh history must not resume from a previous process's checkpoint:
/// use [`eventcore::ProjectionConfig::from_beginning`] on each run, as the
/// demo does. Resuming would omit every event up to the saved position.
///
/// `apply` never fails. If the mutex is poisoned it drops the event and
/// returns `Ok`.
pub struct TransactionHistoryProjector {
    history: Arc<Mutex<TransactionHistory>>,
}

impl TransactionHistoryProjector {
    /// Creates a projector that records into `history`.
    pub fn new(history: Arc<Mutex<TransactionHistory>>) -> Self {
        Self { history }
    }
}

impl Projector for TransactionHistoryProjector {
    type Event = BankEvent;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        if let Ok(mut history) = self.history.lock() {
            history.record(event);
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "bank-transaction-history"
    }
}
