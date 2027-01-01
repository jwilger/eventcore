//! The bank's vocabulary: validated value types, the event enum and the
//! naming of account streams.

use eventcore::{Event, StreamId};
use nutype::nutype;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The name of the person or organization that holds an account.
///
/// `try_new` trims surrounding whitespace and rejects a name that is then
/// empty.
#[nutype(
    sanitize(trim),
    validate(not_empty),
    derive(Debug, Clone, PartialEq, Eq, AsRef, Serialize, Deserialize)
)]
pub struct AccountHolder(String);

/// An amount of money in whole cents, always greater than zero.
///
/// `try_new` rejects zero, so every deposit, withdrawal and transfer moves
/// money.
#[nutype(
    validate(greater = 0),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Into,
        Serialize,
        Deserialize
    )
)]
pub struct MoneyAmount(u32);

/// Converts an amount to signed cents, for read models that add and subtract
/// amounts.
impl From<MoneyAmount> for i64 {
    fn from(amount: MoneyAmount) -> Self {
        let cents: u32 = amount.into();
        i64::from(cents)
    }
}

/// Returns the Stream ID for a new account.
///
/// Each account is a stream of its own, named by a UUIDv7 in hyphenated form,
/// which makes the ID unique and roughly ordered by creation time.
pub fn new_account_id() -> StreamId {
    StreamId::try_new(Uuid::now_v7().to_string()).expect("a uuid string is always a valid StreamId")
}

/// Every fact the bank records.
///
/// Each variant carries the Stream ID of the account it belongs to, and
/// `Event::stream_id` returns it, which is how an event reaches its stream.
/// All variants are stored under the type name `BankEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BankEvent {
    /// An account was opened for a holder.
    AccountOpened {
        /// The Stream ID of the opened account.
        account_id: StreamId,
        /// The name the account was opened under.
        holder: AccountHolder,
    },
    /// Money was paid into an account, by [`Deposit`](crate::Deposit) or as
    /// the receiving half of a [`Transfer`](crate::Transfer).
    MoneyDeposited {
        /// The Stream ID of the account that received the money.
        account_id: StreamId,
        /// The amount paid in.
        amount: MoneyAmount,
    },
    /// Money was taken out of an account, by [`Withdraw`](crate::Withdraw) or
    /// as the sending half of a [`Transfer`](crate::Transfer).
    MoneyWithdrawn {
        /// The Stream ID of the account the money left.
        account_id: StreamId,
        /// The amount taken out.
        amount: MoneyAmount,
    },
}

impl Event for BankEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            BankEvent::AccountOpened { account_id, .. }
            | BankEvent::MoneyDeposited { account_id, .. }
            | BankEvent::MoneyWithdrawn { account_id, .. } => account_id,
        }
    }

    fn event_type_name() -> &'static str {
        "BankEvent"
    }
}
