// ANCHOR: imports
//! Chapter 5: read models.

use std::sync::Arc;
use std::time::Duration;

use eventcore::{ProjectionConfig, run_projection};
use eventcore_memory::InMemoryEventStore;

use crate::eventually::eventually;
use crate::fixtures::{acquire, date, join, lend};
use crate::projections::{Availability, Catalog, CatalogEntry, CatalogProjector, Shared};
// ANCHOR_END: imports

// ANCHOR: catalog_test
#[tokio::test]
async fn the_catalog_shows_where_each_copy_is() {
    // Given two copies, one of them out with a member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let emma = acquire(&store, "8", "Emma").await;
    let ada = join(&store, "12", "Ada").await;
    lend(&store, &dune, &ada).await;

    // When the catalog is projected from the store
    let catalog = Shared::<Catalog>::default();
    run_projection(
        CatalogProjector::new(catalog.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");

    // Then it answers for each copy without reading any stream
    let catalog = catalog.lock().expect("no panic while projecting");
    assert_eq!(
        catalog.entry(&dune),
        Some(&CatalogEntry {
            title: "Dune".to_string(),
            availability: Availability::Out {
                due: date(2026, 3, 23),
            },
        })
    );
    assert_eq!(
        catalog.entry(&emma),
        Some(&CatalogEntry {
            title: "Emma".to_string(),
            availability: Availability::OnShelf,
        })
    );
}
// ANCHOR_END: catalog_test

// ANCHOR: checkpoint_resume
#[tokio::test]
async fn a_later_run_continues_from_the_checkpoint() {
    // Given a catalog that has been projected once
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let catalog = Shared::<Catalog>::default();
    let project = || {
        run_projection(
            CatalogProjector::new(catalog.clone()),
            &store,
            ProjectionConfig::default(),
        )
    };
    project().await.expect("the first run succeeds");

    // When more events are recorded and the projection runs again
    lend(&store, &dune, &ada).await;
    project().await.expect("the second run succeeds");

    // Then the same read model has moved forward
    let catalog = catalog.lock().expect("no panic while projecting");
    assert_eq!(
        catalog.entry(&dune).map(|entry| &entry.availability),
        Some(&Availability::Out {
            due: date(2026, 3, 23),
        })
    );
}
// ANCHOR_END: checkpoint_resume

// ANCHOR: continuous
#[tokio::test]
async fn a_continuous_projection_follows_the_store() {
    // Given a catalog projection running in the background
    let store = Arc::new(InMemoryEventStore::new());
    let catalog = Shared::<Catalog>::default();
    let projection = tokio::spawn({
        let store = store.clone();
        let projector = CatalogProjector::new(catalog.clone());
        let config = ProjectionConfig::default()
            .continuous()
            .poll_interval(Duration::from_millis(10))
            .empty_poll_backoff(Duration::from_millis(10));
        async move { run_projection(projector, store.as_ref(), config).await }
    });

    // When a copy is acquired afterwards
    let dune = acquire(store.as_ref(), "7", "Dune").await;

    // Then the catalog shows it shortly after, with no further call
    eventually(async || {
        catalog
            .lock()
            .expect("no panic while projecting")
            .entry(&dune)
            .is_some()
    })
    .await;

    // And the projection runs until its task is cancelled
    assert!(!projection.is_finished());
    projection.abort();
}
// ANCHOR_END: continuous
