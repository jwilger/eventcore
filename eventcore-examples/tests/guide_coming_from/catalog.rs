//! The catalog state-view slice: one read model, its projector and its
//! Given/Then test.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use eventcore::{
    ProjectionConfig, Projector, RetryPolicy, StreamId, StreamPosition, execute, run_projection,
};
use eventcore_memory::InMemoryEventStore;

use crate::lend_copy::lend;
use crate::library::{LibraryEvent, acquired, copy_stream, date, joined, member_stream};
use crate::support::given;

/// A read model shared between the projector that writes it and the code that
/// queries it.
pub(crate) type Shared<T> = Arc<Mutex<T>>;

/// A thread panicked while it held the read model's lock.
#[derive(Debug, thiserror::Error)]
#[error("the read model is unusable because a thread panicked while updating it")]
pub(crate) struct ReadModelPoisoned;

// ANCHOR: read_model
/// Where a copy is right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Availability {
    OnShelf,
    Out { due: NaiveDate },
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    pub(crate) title: String,
    pub(crate) availability: Availability,
}

/// The read model: every copy the library owns, by stream. Here it is a map
/// in memory. A deployed one is usually a table.
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    copies: HashMap<StreamId, CatalogEntry>,
}

impl Catalog {
    pub(crate) fn entry(&self, copy: &StreamId) -> Option<&CatalogEntry> {
        self.copies.get(copy)
    }

    fn record(&mut self, event: LibraryEvent) {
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
// ANCHOR_END: read_model

// ANCHOR: projector
pub(crate) struct CatalogProjector {
    catalog: Shared<Catalog>,
}

impl CatalogProjector {
    pub(crate) fn new(catalog: Shared<Catalog>) -> Self {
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

    /// The checkpoint is stored under this name.
    fn name(&self) -> &str {
        "catalog"
    }
}
// ANCHOR_END: projector

// ANCHOR: view_test
#[tokio::test]
async fn the_catalog_shows_a_lent_copy_as_out_with_its_due_date() {
    // Given: copy 7 was acquired, and lent to member 12 on 2 March
    let store = InMemoryEventStore::new();
    given(&store, vec![acquired("7", "Dune"), joined("12", "Ada")]).await;
    let lent = execute(&store, lend("7", "12"), RetryPolicy::new()).await;
    assert!(lent.is_ok());

    // When: the projection runs once
    let catalog = Shared::<Catalog>::default();
    let ran = run_projection(
        CatalogProjector::new(catalog.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await;
    assert!(ran.is_ok());

    // Then: the catalog lists the copy as out, due 21 days later
    let catalog = catalog.lock().expect("no thread panicked");
    assert_eq!(
        catalog.entry(&copy_stream("7")),
        Some(&CatalogEntry {
            title: "Dune".to_string(),
            availability: Availability::Out {
                due: date(2026, 3, 23),
            },
        })
    );
}
// ANCHOR_END: view_test

#[tokio::test]
async fn the_catalog_shows_returned_and_reserved_copies() {
    // Given: one copy that came back, and one that was set aside for a member
    let store = InMemoryEventStore::new();
    given(
        &store,
        vec![
            acquired("8", "Emma"),
            LibraryEvent::CopyLent {
                copy: copy_stream("8"),
                member: member_stream("12"),
                due: date(2026, 3, 23),
            },
            LibraryEvent::CopyReturned {
                copy: copy_stream("8"),
            },
            acquired("9", "Ulysses"),
            LibraryEvent::HoldPlaced {
                copy: copy_stream("9"),
                member: member_stream("30"),
            },
            LibraryEvent::CopyReserved {
                copy: copy_stream("9"),
                member: member_stream("30"),
            },
        ],
    )
    .await;

    // When: the projection runs once
    let catalog = Shared::<Catalog>::default();
    let ran = run_projection(
        CatalogProjector::new(catalog.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await;
    assert!(ran.is_ok());

    // Then: each copy shows where it is now
    let catalog = catalog.lock().expect("no thread panicked");
    let availability = |barcode: &str| {
        catalog
            .entry(&copy_stream(barcode))
            .map(|entry| entry.availability.clone())
    };
    assert_eq!(availability("8"), Some(Availability::OnShelf));
    assert_eq!(availability("9"), Some(Availability::Reserved));
}
