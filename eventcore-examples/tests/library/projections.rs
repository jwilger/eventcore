// ANCHOR: catalog
//! Read models: data built from the library's events to answer questions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use eventcore::{Projector, StreamId, StreamPosition};

use crate::events::LibraryEvent;

/// Where a copy is right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    OnShelf,
    Out { due: NaiveDate },
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub title: String,
    pub availability: Availability,
}

/// Every copy the library owns, by stream.
#[derive(Debug, Default)]
pub struct Catalog {
    copies: HashMap<StreamId, CatalogEntry>,
}

impl Catalog {
    pub fn entry(&self, copy: &StreamId) -> Option<&CatalogEntry> {
        self.copies.get(copy)
    }

    pub fn record(&mut self, event: LibraryEvent) {
        match event {
            LibraryEvent::CopyAcquired { copy, title } => {
                let _ = self.copies.insert(
                    copy,
                    CatalogEntry {
                        title,
                        availability: Availability::OnShelf,
                    },
                );
            }
            LibraryEvent::CopyLent { copy, due, .. } => {
                self.set(&copy, Availability::Out { due });
            }
            LibraryEvent::CopyReturned { copy } => self.set(&copy, Availability::OnShelf),
            LibraryEvent::CopyReserved { copy, .. } => self.set(&copy, Availability::Reserved),
            LibraryEvent::HoldPlaced { .. }
            | LibraryEvent::MemberJoined { .. }
            | LibraryEvent::LoanOpened { .. }
            | LibraryEvent::LoanClosed { .. } => {}
        }
    }

    fn set(&mut self, copy: &StreamId, availability: Availability) {
        if let Some(entry) = self.copies.get_mut(copy) {
            entry.availability = availability;
        }
    }
}
// ANCHOR_END: catalog

// ANCHOR: shared
/// A read model shared between the projector that writes it and the code that
/// queries it.
pub type Shared<T> = Arc<Mutex<T>>;

/// A thread panicked while it held the read model's lock.
#[derive(Debug, thiserror::Error)]
#[error("the read model is unusable because a thread panicked while updating it")]
pub struct ReadModelPoisoned;
// ANCHOR_END: shared

// ANCHOR: catalog_projector
pub struct CatalogProjector {
    catalog: Shared<Catalog>,
}

impl CatalogProjector {
    pub fn new(catalog: Shared<Catalog>) -> Self {
        Self { catalog }
    }
}

impl Projector for CatalogProjector {
    type Event = LibraryEvent;
    type Error = ReadModelPoisoned;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.catalog
            .lock()
            .map_err(|_| ReadModelPoisoned)?
            .record(event);
        Ok(())
    }

    fn name(&self) -> &str {
        "catalog"
    }
}
// ANCHOR_END: catalog_projector

// ANCHOR: open_loans
/// The copies each member has out, and when each is due.
#[derive(Debug, Default)]
pub struct OpenLoans {
    loans: HashMap<StreamId, HashMap<StreamId, NaiveDate>>,
}

impl OpenLoans {
    /// A member's open loans, soonest due first.
    pub fn open_loans(&self, member: &StreamId) -> Vec<(StreamId, NaiveDate)> {
        let mut loans: Vec<(StreamId, NaiveDate)> = self
            .loans
            .get(member)
            .into_iter()
            .flatten()
            .map(|(copy, due)| (copy.clone(), *due))
            .collect();
        loans.sort_by(|a, b| (a.1, a.0.as_ref()).cmp(&(b.1, b.0.as_ref())));
        loans
    }

    fn record(&mut self, event: LibraryEvent) {
        match event {
            LibraryEvent::LoanOpened { member, copy, due } => {
                let _ = self.loans.entry(member).or_default().insert(copy, due);
            }
            LibraryEvent::LoanClosed { member, copy } => {
                if let Some(loans) = self.loans.get_mut(&member) {
                    let _ = loans.remove(&copy);
                }
            }
            _ => {}
        }
    }
}

pub struct OpenLoansProjector {
    loans: Shared<OpenLoans>,
}

impl OpenLoansProjector {
    pub fn new(loans: Shared<OpenLoans>) -> Self {
        Self { loans }
    }
}

impl Projector for OpenLoansProjector {
    type Event = LibraryEvent;
    type Error = ReadModelPoisoned;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.loans
            .lock()
            .map_err(|_| ReadModelPoisoned)?
            .record(event);
        Ok(())
    }

    fn name(&self) -> &str {
        "open-loans"
    }
}
// ANCHOR_END: open_loans
