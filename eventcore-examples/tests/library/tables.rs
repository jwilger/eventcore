// ANCHOR: tables
//! The library's durable read models: tables in a SQLite file of their own.

use std::path::Path;
use std::sync::{Arc, Mutex};

use eventcore::sqlite::rusqlite::{self, Connection};
use eventcore::{Projector, StreamId, StreamPosition};

use crate::events::LibraryEvent;

#[derive(Debug, thiserror::Error)]
pub enum TablesError {
    #[error("the read-model database failed: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("the read-model database is unusable because a thread panicked while using it")]
    Poisoned,
}

/// A handle on the read-model database. Clones share one connection.
#[derive(Clone)]
pub struct Tables {
    connection: Arc<Mutex<Connection>>,
}

impl Tables {
    /// Open the file, creating it and its tables if they do not exist.
    pub fn open(path: &Path) -> Result<Self, TablesError> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS catalog (
                 copy   TEXT PRIMARY KEY,
                 title  TEXT NOT NULL,
                 status TEXT NOT NULL,
                 due    TEXT
             );
             CREATE TABLE IF NOT EXISTS holds (
                 copy   TEXT NOT NULL,
                 member TEXT NOT NULL,
                 PRIMARY KEY (copy, member)
             );
             CREATE TABLE IF NOT EXISTS loans (
                 member TEXT NOT NULL,
                 copy   TEXT NOT NULL,
                 due    TEXT NOT NULL,
                 PRIMARY KEY (member, copy)
             );",
        )?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>, TablesError> {
        self.connection.lock().map_err(|_| TablesError::Poisoned)
    }
}
// ANCHOR_END: tables

// ANCHOR: record
impl Tables {
    /// Bring the tables up to date with one event. Every statement leaves the
    /// same rows behind when it runs twice.
    pub fn record(&self, event: &LibraryEvent) -> Result<(), TablesError> {
        let connection = self.connection()?;
        match event {
            LibraryEvent::CopyAcquired { copy, title } => write(
                &connection,
                "INSERT INTO catalog (copy, title, status) VALUES (?1, ?2, 'on the shelf')
                 ON CONFLICT (copy) DO NOTHING",
                (copy.as_ref(), title),
            ),
            LibraryEvent::CopyLent { copy, member, due } => {
                write(
                    &connection,
                    "UPDATE catalog SET status = 'out', due = ?2 WHERE copy = ?1",
                    (copy.as_ref(), due.to_string()),
                )?;
                write(
                    &connection,
                    "DELETE FROM holds WHERE copy = ?1 AND member = ?2",
                    (copy.as_ref(), member.as_ref()),
                )
            }
            LibraryEvent::CopyReturned { copy } => write(
                &connection,
                "UPDATE catalog SET status = 'on the shelf', due = NULL WHERE copy = ?1",
                [copy.as_ref()],
            ),
            LibraryEvent::CopyReserved { copy, member } => {
                write(
                    &connection,
                    "UPDATE catalog SET status = 'reserved', due = NULL WHERE copy = ?1",
                    [copy.as_ref()],
                )?;
                write(
                    &connection,
                    "DELETE FROM holds WHERE copy = ?1 AND member = ?2",
                    (copy.as_ref(), member.as_ref()),
                )
            }
            LibraryEvent::HoldPlaced { copy, member } => write(
                &connection,
                "INSERT OR IGNORE INTO holds (copy, member) VALUES (?1, ?2)",
                (copy.as_ref(), member.as_ref()),
            ),
            LibraryEvent::LoanOpened { member, copy, due } => write(
                &connection,
                "INSERT OR REPLACE INTO loans (member, copy, due) VALUES (?1, ?2, ?3)",
                (member.as_ref(), copy.as_ref(), due.to_string()),
            ),
            LibraryEvent::LoanClosed { member, copy } => write(
                &connection,
                "DELETE FROM loans WHERE member = ?1 AND copy = ?2",
                (member.as_ref(), copy.as_ref()),
            ),
            LibraryEvent::MemberJoined { .. } => Ok(()),
        }
    }
}

fn write(
    connection: &Connection,
    statement: &str,
    values: impl rusqlite::Params,
) -> Result<(), TablesError> {
    let _ = connection.execute(statement, values)?;
    Ok(())
}

pub struct TablesProjector {
    tables: Tables,
}

impl TablesProjector {
    pub fn new(tables: Tables) -> Self {
        Self { tables }
    }
}

impl Projector for TablesProjector {
    type Event = LibraryEvent;
    type Error = TablesError;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.tables.record(&event)
    }

    fn name(&self) -> &str {
        "library-tables"
    }
}
// ANCHOR_END: record

// ANCHOR: queries
/// One line of the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRow {
    pub copy: String,
    pub title: String,
    pub status: String,
    pub due: Option<String>,
}

impl Tables {
    /// Every copy the library owns, in barcode order.
    pub fn catalog(&self) -> Result<Vec<CatalogRow>, TablesError> {
        let connection = self.connection()?;
        let mut query =
            connection.prepare("SELECT copy, title, status, due FROM catalog ORDER BY copy")?;
        let rows = query.query_map([], |row| {
            Ok(CatalogRow {
                copy: row.get(0)?,
                title: row.get(1)?,
                status: row.get(2)?,
                due: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The copies a member has out and when each is due, soonest first.
    pub fn open_loans(&self, member: &StreamId) -> Result<Vec<(String, String)>, TablesError> {
        let connection = self.connection()?;
        let mut query = connection
            .prepare("SELECT copy, due FROM loans WHERE member = ?1 ORDER BY due, copy")?;
        let rows = query.query_map([member.as_ref()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The automation's to-do list: copies on the shelf that somebody is
    /// waiting for.
    pub fn copies_awaiting_reservation(&self) -> Result<Vec<StreamId>, TablesError> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT copy FROM catalog
             WHERE status = 'on the shelf' AND copy IN (SELECT copy FROM holds)",
        )?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|copy| StreamId::try_new(copy).ok())
            .collect())
    }
}
// ANCHOR_END: queries
