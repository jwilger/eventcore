// ANCHOR: open
//! The lending desk: the library as a running program.

use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use eventcore::sqlite::{SqliteEventStore, SqliteEventStoreError};
use eventcore::{CommandLogic, ProjectionConfig, RetryPolicy, execute, run_projection};
use tokio::task::JoinHandle;

use crate::acquire_copy::AcquireCopy;
use crate::automation::reserve_copies;
use crate::domain::{try_copy_stream, try_member_stream};
use crate::errors::desk_message;
use crate::join_library::JoinLibrary;
use crate::lend_copy::LendCopy;
use crate::place_hold::PlaceHold;
use crate::return_copy::ReturnCopy;
use crate::stores::open_sqlite;
use crate::tables::{Tables, TablesError, TablesProjector};

/// How long the reservation automation rests between passes.
const PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
pub enum DeskError {
    #[error("could not create the library's directory: {0}")]
    Directory(#[from] std::io::Error),
    #[error("could not open the event store: {0}")]
    Store(#[from] SqliteEventStoreError),
    #[error(transparent)]
    Tables(#[from] TablesError),
}

pub struct Desk {
    store: Arc<SqliteEventStore>,
    tables: Tables,
    background: Vec<JoinHandle<()>>,
}

impl Desk {
    /// Open the library kept in `directory`, creating it if it is new, and
    /// start the work that runs behind the desk.
    pub async fn open(directory: &Path) -> Result<Self, DeskError> {
        std::fs::create_dir_all(directory)?;
        let store = Arc::new(open_sqlite(&directory.join("events.db")).await?);
        let tables = Tables::open(&directory.join("read-models.db"))?;

        let projection = tokio::spawn({
            let store = store.clone();
            let projector = TablesProjector::new(tables.clone());
            async move {
                let config = ProjectionConfig::default().continuous();
                let stopped = run_projection(projector, store.as_ref(), config).await;
                eprintln!("the read models have stopped updating: {stopped:?}");
            }
        });

        let automation = tokio::spawn({
            let (store, tables) = (store.clone(), tables.clone());
            async move {
                let stopped = reserve_continuously(store.as_ref(), &tables).await;
                eprintln!("reservations have stopped: {stopped}");
            }
        });

        Ok(Self {
            store,
            tables,
            background: vec![projection, automation],
        })
    }

    /// A stopped worker cannot make further progress while the tests wait.
    #[cfg(test)]
    pub(crate) fn assert_running(&self) {
        for task in &self.background {
            assert!(
                !task.is_finished(),
                "desk worker stopped; check its error above"
            );
        }
    }

    /// Stop the background work and wait for it to let go of the store.
    pub async fn close(self) {
        for task in self.background {
            task.abort();
            let _ = task.await;
        }
    }
}

/// The automation from chapter 6, reading its to-do list from the tables.
async fn reserve_continuously(store: &SqliteEventStore, tables: &Tables) -> String {
    loop {
        let copies = match tables.copies_awaiting_reservation() {
            Ok(copies) => copies,
            Err(error) => return error.to_string(),
        };
        if let Err(error) = reserve_copies(store, &copies).await {
            return error.to_string();
        }
        tokio::time::sleep(PAUSE).await;
    }
}
// ANCHOR_END: open

// ANCHOR: request
const USAGE: &str = "Requests: acquire <barcode> <title> | join <number> <name> | \
                     lend <barcode> <number> | hold <barcode> <number> | return <barcode> | \
                     catalog | loans <number>";

impl Desk {
    /// Carry out one line typed at the desk and return what the terminal
    /// shows. `today` is the caller's clock reading.
    pub async fn request(&self, line: &str, today: NaiveDate) -> String {
        self.answer(line, today)
            .await
            .unwrap_or_else(|problem| problem)
    }

    async fn answer(&self, line: &str, today: NaiveDate) -> Result<String, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        Ok(match words.as_slice() {
            ["acquire", barcode, title @ ..] if !title.is_empty() => {
                let copy = try_copy_stream(barcode).map_err(text)?;
                let title = title.join(" ");
                self.issue(AcquireCopy { copy, title }).await
            }
            ["join", number, name @ ..] => {
                let member = try_member_stream(number).map_err(text)?;
                let name = name.join(" ");
                self.issue(JoinLibrary { member, name }).await
            }
            ["lend", barcode, number] => {
                let copy = try_copy_stream(barcode).map_err(text)?;
                let member = try_member_stream(number).map_err(text)?;
                self.issue(LendCopy {
                    copy,
                    member,
                    today,
                })
                .await
            }
            ["hold", barcode, number] => {
                let copy = try_copy_stream(barcode).map_err(text)?;
                let member = try_member_stream(number).map_err(text)?;
                self.issue(PlaceHold { copy, member }).await
            }
            ["return", barcode] => {
                let copy = try_copy_stream(barcode).map_err(text)?;
                self.issue(ReturnCopy { copy }).await
            }
            ["catalog"] => {
                let rows = self.tables.catalog().map_err(text)?;
                let lines: Vec<String> = rows
                    .into_iter()
                    .map(|row| match row.due {
                        Some(due) => {
                            format!("{}  {}  {}, due {due}", row.copy, row.title, row.status)
                        }
                        None => format!("{}  {}  {}", row.copy, row.title, row.status),
                    })
                    .collect();
                lines.join("\n")
            }
            ["loans", number] => {
                let member = try_member_stream(number).map_err(text)?;
                let loans = self.tables.open_loans(&member).map_err(text)?;
                let lines: Vec<String> = loans
                    .into_iter()
                    .map(|(copy, due)| format!("{copy}  due {due}"))
                    .collect();
                lines.join("\n")
            }
            _ => USAGE.to_string(),
        })
    }

    async fn issue<C: CommandLogic>(&self, command: C) -> String {
        let outcome = execute(self.store.as_ref(), command, RetryPolicy::new())
            .await
            .map(|_| ());
        desk_message(&outcome)
    }
}

fn text(problem: impl Display) -> String {
    problem.to_string()
}
// ANCHOR_END: request
