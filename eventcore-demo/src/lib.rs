//! A small bank built on EventCore, written to be read and run.
//!
//! The crate shows a complete application in one place: four commands, one of
//! which moves money between two accounts in a single atomic write, and a
//! projector that builds a read model from the stored events. It uses only
//! the stable API an application would use. It is not published and nothing
//! depends on it. The guide's
//! [tutorial](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/01-first-command.md)
//! teaches the same ideas step by step with a lending library; read the
//! tutorial to learn EventCore and this crate to see the pieces together.
//!
//! # Run it
//!
//! The binary runs a fixed script against PostgreSQL. From the repository
//! root:
//!
//! ```sh
//! docker-compose up -d
//! cargo run -p eventcore-demo
//! ```
//!
//! `docker-compose.yml` starts PostgreSQL on port 5433, which is where the
//! program connects unless `DATABASE_URL` names another database. The program
//! creates EventCore's tables, opens an account for Alice and one for Bob,
//! deposits into both, transfers 300 cents from Alice to Bob, and prints the
//! balances and the transaction log from the read model.
//!
//! Each run opens two new accounts, and earlier runs' events stay in the
//! database. Since the read model lives only in memory, each run uses
//! [`eventcore::ProjectionConfig::from_beginning`] to replay the whole bank
//! history. Two runs against a fresh database report four accounts and
//! 2,500 cents in total on the second run.
//!
//! The tests need no database except the last:
//!
//! ```sh
//! cargo test -p eventcore-demo --test bank_account_test
//! cargo test -p eventcore-demo --test postgres_e2e_test
//! ```
//!
//! # Example
//!
//! The same flow on the in-memory store, as the tests run it:
//!
//! ```
//! use std::sync::{Arc, Mutex};
//!
//! use eventcore::{ProjectionConfig, RetryPolicy, execute, run_projection};
//! use eventcore_demo::{
//!     AccountHolder, Deposit, MoneyAmount, OpenAccount, TransactionHistory,
//!     TransactionHistoryProjector, Transfer, new_account_id,
//! };
//! use eventcore_memory::InMemoryEventStore;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let store = InMemoryEventStore::new();
//! let alice = new_account_id();
//! let bob = new_account_id();
//!
//! for (account_id, holder) in [(&alice, "Alice"), (&bob, "Bob")] {
//!     let open = OpenAccount {
//!         account_id: account_id.clone(),
//!         holder: AccountHolder::try_new(holder.to_string())?,
//!     };
//!     execute(&store, open, RetryPolicy::new()).await?;
//! }
//! let deposit = Deposit {
//!     account_id: alice.clone(),
//!     amount: MoneyAmount::try_new(1_000)?,
//! };
//! execute(&store, deposit, RetryPolicy::new()).await?;
//!
//! // One command, two streams: both events are stored or neither is.
//! let transfer = Transfer {
//!     from: alice.clone(),
//!     to: bob.clone(),
//!     amount: MoneyAmount::try_new(300)?,
//! };
//! execute(&store, transfer, RetryPolicy::new()).await?;
//!
//! let history = Arc::new(Mutex::new(TransactionHistory::default()));
//! run_projection(
//!     TransactionHistoryProjector::new(history.clone()),
//!     &store,
//!     ProjectionConfig::default().from_beginning(),
//! )
//! .await?;
//!
//! let history = history.lock().expect("no panic while projecting");
//! assert_eq!(history.balance_of(&alice), Some(MoneyAmount::try_new(700)?));
//! assert_eq!(history.balance_of(&bob), Some(MoneyAmount::try_new(300)?));
//! assert_eq!(history.total_balance(), 1_000);
//! # Ok(())
//! # }
//! ```
//!
//! # What to read
//!
//! | Item | Shows |
//! | --- | --- |
//! | [`Transfer`] | A command that declares two streams, folds both into one state and writes to both atomically. Read this first. |
//! | [`OpenAccount`], [`Deposit`], [`Withdraw`] | Single-stream commands, each with its own refusal type. |
//! | [`BankEvent`], [`MoneyAmount`], [`AccountHolder`] | One event enum for the application, and validated types for the values it carries. |
//! | [`TransactionHistory`], [`TransactionHistoryProjector`] | A read model folded by a projector, separate from the state the commands fold for their decisions. |
//!
//! [One decision, two streams](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/tutorial/03-multi-stream.md)
//! explains the multi-stream write, and
//! [Run on PostgreSQL](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/postgres.md)
//! the backend the binary uses.

mod commands;
mod domain;
mod projections;

pub use commands::{
    Deposit, DepositError, OpenAccount, OpenAccountError, Transfer, TransferError, Withdraw,
    WithdrawError,
};
pub use domain::{AccountHolder, BankEvent, MoneyAmount, new_account_id};
pub use projections::{TransactionEntry, TransactionHistory, TransactionHistoryProjector};
