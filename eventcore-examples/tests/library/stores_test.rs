// ANCHOR: imports
//! Chapter 8: a durable store.

use eventcore::{ProjectionConfig, StreamId, run_projection};
use eventcore_types::EventStore;

use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::fixtures::{acquire, date, join, lend};
use crate::lend_copy::LendCopy;
use crate::projections::{Catalog, CatalogProjector, Shared};
use crate::stores::open_sqlite;
use crate::support::{history, run};
// ANCHOR_END: imports

// ANCHOR: any_store
/// Acquire a copy, enroll a member and lend one to the other, on any store.
async fn lend_one_copy<S: EventStore>(store: &S) -> (StreamId, StreamId) {
    let dune = acquire(store, "7", "Dune").await;
    let ada = join(store, "12", "Ada").await;
    lend(store, &dune, &ada).await;
    (dune, ada)
}
// ANCHOR_END: any_store

// ANCHOR: sqlite_test
#[tokio::test]
async fn a_loan_survives_closing_and_reopening_the_database() {
    // Given a database file in which a copy was lent, now closed
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("events.db");
    let (dune, ada) = {
        let store = open_sqlite(&path).await.expect("the database opens");
        lend_one_copy(&store).await
    };

    // When the file is opened again
    let store = open_sqlite(&path).await.expect("the database reopens");

    // Then the copy's history is still there
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::CopyLent {
            copy: dune.clone(),
            member: ada.clone(),
            due: date(2026, 3, 23),
        })
    );

    // And the next decision is made from it
    let error = run(
        &store,
        LendCopy {
            copy: dune,
            member: ada,
            today: date(2026, 3, 9),
        },
    )
    .await
    .expect_err("the copy is still out");
    assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOnShelf));
}
// ANCHOR_END: sqlite_test

// ANCHOR: durable_checkpoint
#[tokio::test]
async fn a_durable_checkpoint_outlives_a_read_model_held_in_memory() {
    // Given a database whose catalog projection has run, and a process that
    // then stopped, taking its in-memory catalog with it
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("events.db");
    let dune = {
        let store = open_sqlite(&path).await.expect("the database opens");
        let (dune, _ada) = lend_one_copy(&store).await;
        let catalog = Shared::<Catalog>::default();
        run_projection(
            CatalogProjector::new(catalog.clone()),
            &store,
            ProjectionConfig::default(),
        )
        .await
        .expect("the projection runs");
        assert!(
            catalog
                .lock()
                .expect("no panic while projecting")
                .entry(&dune)
                .is_some()
        );
        dune
    };

    // When a new process starts with an empty catalog and the same projector
    let store = open_sqlite(&path).await.expect("the database reopens");
    let catalog = Shared::<Catalog>::default();
    run_projection(
        CatalogProjector::new(catalog.clone()),
        &store,
        ProjectionConfig::default(),
    )
    .await
    .expect("the projection runs");

    // Then the stored checkpoint skips the history, and the catalog stays empty
    let catalog = catalog.lock().expect("no panic while projecting");
    assert_eq!(catalog.entry(&dune), None);
}
// ANCHOR_END: durable_checkpoint
