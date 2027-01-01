//! Examples for `concepts/projections.md`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use eventcore::{
    FailureContext, FailureStrategy, ProjectionConfig, ProjectionError, Projector, RetryCount,
    StreamId, StreamPosition, run_projection,
};
use eventcore_memory::InMemoryEventStore;

use crate::domain::LibraryEvent;
use crate::support::{acquired, copy_stream, due, given, lent, member_stream};

// ANCHOR: catalog_projector
/// Where a copy is right now, as the catalog shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Availability {
    OnShelf,
    Out { due: NaiveDate },
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogEntry {
    title: String,
    availability: Availability,
}

/// The catalog read model: every copy the library owns, by stream. The runner
/// takes ownership of the projector, so the read model lives behind a shared
/// handle that the rest of the application keeps a clone of.
type Catalog = Arc<Mutex<HashMap<StreamId, CatalogEntry>>>;

#[derive(Debug, thiserror::Error)]
enum CatalogError {
    #[error("copy {0} has no title")]
    Untitled(StreamId),
    #[error("the catalog is unavailable")]
    Unavailable,
}

struct CatalogProjector {
    catalog: Catalog,
    /// What to do with a copy that was acquired without a title.
    on_untitled: FailureStrategy,
    /// How many more times the catalog refuses to be written. Stands in for a
    /// database that is briefly unreachable.
    outages: u32,
}

impl Projector for CatalogProjector {
    type Event = LibraryEvent;
    type Error = CatalogError;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        if self.outages > 0 {
            self.outages -= 1;
            return Err(CatalogError::Unavailable);
        }

        let mut catalog = self.catalog.lock().expect("catalog lock");
        let mut set = |copy: &StreamId, availability| {
            if let Some(entry) = catalog.get_mut(copy) {
                entry.availability = availability;
            }
        };
        match event {
            LibraryEvent::CopyAcquired { copy, title } => {
                if title.is_empty() {
                    return Err(CatalogError::Untitled(copy));
                }
                let availability = Availability::OnShelf;
                let _ = catalog.insert(
                    copy,
                    CatalogEntry {
                        title,
                        availability,
                    },
                );
            }
            LibraryEvent::CopyLent { copy, due, .. } => set(&copy, Availability::Out { due }),
            LibraryEvent::CopyReturned { copy } => set(&copy, Availability::OnShelf),
            LibraryEvent::CopyReserved { copy, .. } => set(&copy, Availability::Reserved),
            // Holds and everything in member streams leave the catalog as it is.
            _ => {}
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "catalog"
    }

    fn on_error(&mut self, ctx: FailureContext<'_, Self::Error>) -> FailureStrategy {
        // Record individual retries or skips here. The runner reports fatal
        // failures and exhausted retries to its caller.
        match ctx.error {
            // An outage passes: try the same event again, a few times.
            CatalogError::Unavailable if ctx.retry_count < RetryCount::new(3) => {
                FailureStrategy::Retry
            }
            CatalogError::Unavailable => FailureStrategy::Fatal,
            // A bad event stays bad: the choice is to stop or to move past it.
            CatalogError::Untitled(_) => self.on_untitled,
        }
    }
}
// ANCHOR_END: catalog_projector

fn catalog_projector(catalog: &Catalog, on_untitled: FailureStrategy) -> CatalogProjector {
    CatalogProjector {
        catalog: Arc::clone(catalog),
        on_untitled,
        outages: 0,
    }
}

/// The titles in the catalog, in alphabetical order.
fn titles(catalog: &Catalog) -> Vec<String> {
    let catalog = catalog.lock().expect("catalog lock");
    let mut titles: Vec<String> = catalog.values().map(|entry| entry.title.clone()).collect();
    titles.sort();
    titles
}

// ANCHOR: checkpoint_resume
#[tokio::test]
async fn a_later_run_resumes_after_the_last_checkpoint() {
    // Given a copy that was acquired and lent, and a catalog built from that
    let store = InMemoryEventStore::new();
    let copy = copy_stream("7");
    given(
        &store,
        &copy,
        vec![acquired(&copy, "Dune"), lent(&copy, &member_stream("12"))],
    )
    .await;
    let catalog = Catalog::default();
    run_projection(
        catalog_projector(&catalog, FailureStrategy::Fatal),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the first run succeeds");

    // When the copy comes back and a new projector with the same name runs
    // against a new, empty catalog
    given(
        &store,
        &copy,
        vec![LibraryEvent::CopyReturned { copy: copy.clone() }],
    )
    .await;
    let rebuilt = Catalog::default();
    run_projection(
        catalog_projector(&rebuilt, FailureStrategy::Fatal),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the second run succeeds");

    // Then the second run received only `CopyReturned`: the checkpoint is
    // stored under the projector's name, and it says the first two events are
    // done. The new catalog never learns that the copy exists.
    assert!(rebuilt.lock().expect("catalog lock").is_empty());
    assert_eq!(
        catalog.lock().expect("catalog lock").get(&copy),
        Some(&CatalogEntry {
            title: "Dune".to_string(),
            availability: Availability::Out { due: due() },
        })
    );
}
// ANCHOR_END: checkpoint_resume

async fn a_store_with_an_untitled_copy_between_two_good_ones() -> InMemoryEventStore {
    let store = InMemoryEventStore::new();
    for (barcode, title) in [("7", "Dune"), ("8", ""), ("9", "Ulysses")] {
        let copy = copy_stream(barcode);
        given(&store, &copy, vec![acquired(&copy, title)]).await;
    }
    store
}

// ANCHOR: fatal
#[tokio::test]
async fn a_fatal_failure_stops_the_run_at_the_failed_event() {
    // Given three acquisitions, the second of which the catalog cannot accept
    let store = a_store_with_an_untitled_copy_between_two_good_ones().await;
    let catalog = Catalog::default();

    // When the projector treats that failure as fatal
    let result = run_projection(
        catalog_projector(&catalog, FailureStrategy::Fatal),
        &store,
        ProjectionConfig::default(),
    )
    .await;

    // Then the run ends with an error, having applied only the first event
    assert!(matches!(result, Err(ProjectionError::Failed(_))));
    assert_eq!(titles(&catalog), ["Dune"]);

    // And running again fails in the same place: the checkpoint is still
    // before the bad event, so nothing after it is ever reached
    let result = run_projection(
        catalog_projector(&catalog, FailureStrategy::Fatal),
        &store,
        ProjectionConfig::default(),
    )
    .await;
    assert!(matches!(result, Err(ProjectionError::Failed(_))));
    assert_eq!(titles(&catalog), ["Dune"]);
}
// ANCHOR_END: fatal

// ANCHOR: skip
#[tokio::test]
async fn skipping_moves_the_checkpoint_past_the_failed_event() {
    // Given the same three acquisitions
    let store = a_store_with_an_untitled_copy_between_two_good_ones().await;
    let catalog = Catalog::default();

    // When the projector skips the event it cannot accept
    run_projection(
        catalog_projector(&catalog, FailureStrategy::Skip),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the run completes");

    // Then the other two copies are in the catalog and the untitled one is
    // missing from it for good
    assert_eq!(titles(&catalog), ["Dune", "Ulysses"]);
}
// ANCHOR_END: skip

// ANCHOR: retry
#[tokio::test]
async fn retrying_applies_the_same_event_again_after_a_delay() {
    // Given one acquisition, and a catalog that refuses its next two writes
    let store = InMemoryEventStore::new();
    let copy = copy_stream("7");
    given(&store, &copy, vec![acquired(&copy, "Dune")]).await;
    let catalog = Catalog::default();
    let projector = CatalogProjector {
        catalog: Arc::clone(&catalog),
        on_untitled: FailureStrategy::Fatal,
        outages: 2,
    };

    // When the projector asks for a retry on each refusal
    let config = ProjectionConfig::default().event_retry_delay(Duration::from_millis(1));
    run_projection(projector, &store, config)
        .await
        .expect("the third try succeeds");

    // Then the event was applied once the outage had passed
    assert_eq!(titles(&catalog), ["Dune"]);
}
// ANCHOR_END: retry

// ANCHOR: leadership
#[tokio::test]
async fn a_second_runner_with_the_same_name_is_refused() {
    // Given a catalog projector already running continuously
    let store = Arc::new(InMemoryEventStore::new());
    let leader = tokio::spawn({
        let store = Arc::clone(&store);
        let projector = catalog_projector(&Catalog::default(), FailureStrategy::Fatal);
        async move { run_projection(projector, &store, ProjectionConfig::default().continuous()).await }
    });

    tokio::task::yield_now().await; // let it start and take the lock

    // When a second projector with the same name starts
    let result = run_projection(
        catalog_projector(&Catalog::default(), FailureStrategy::Fatal),
        &store,
        ProjectionConfig::default(),
    )
    .await;

    // Then it reports contention at once and applies nothing
    assert!(matches!(
        result,
        Err(ProjectionError::LeadershipBusy { .. })
    ));

    // And the only way to stop the continuous runner is to drop its future
    leader.abort();
}
// ANCHOR_END: leadership
