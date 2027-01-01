// ANCHOR: imports
//! Chapter 4: discovering streams at run time.

use eventcore::{RetryPolicy, execute};
use eventcore_memory::InMemoryEventStore;

use crate::errors::{LibraryError, refusal};
use crate::events::LibraryEvent;
use crate::fixtures::{acquire, join, lend};
use crate::racing_store::RacingStore;
use crate::return_copy::ReturnCopy;
use crate::support::{history, run};
// ANCHOR_END: imports

// ANCHOR: return_by_barcode
#[tokio::test]
async fn returning_a_copy_by_barcode_closes_the_borrowers_loan() {
    // Given a copy that is out with a member
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    lend(&store, &dune, &ada).await;

    // When the desk scans the barcode, knowing nothing about the borrower
    run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");

    // Then the copy's stream records the return
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&LibraryEvent::CopyReturned { copy: dune.clone() })
    );

    // And the loan is closed in the stream the command found for itself
    assert_eq!(
        history(&store, &ada).await.last(),
        Some(&LibraryEvent::LoanClosed {
            member: ada,
            copy: dune,
        })
    );
}
// ANCHOR_END: return_by_barcode

// ANCHOR: return_not_out
#[tokio::test]
async fn returning_a_copy_that_is_not_out_is_refused() {
    // Given a copy that is on the shelf
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;

    // When the desk scans it as a return
    let error = run(&store, ReturnCopy { copy: dune.clone() })
        .await
        .expect_err("nobody has the copy");

    // Then the command refuses and the stream is unchanged
    assert_eq!(refusal(&error), Some(&LibraryError::CopyNotOut));
    assert_eq!(history(&store, &dune).await.len(), 1);
}
// ANCHOR_END: return_not_out

// ANCHOR: rediscovery
#[tokio::test]
async fn a_retry_discovers_the_borrower_again() {
    // Given a copy that is out with Ada
    let store = InMemoryEventStore::new();
    let dune = acquire(&store, "7", "Dune").await;
    let ada = join(&store, "12", "Ada").await;
    let grace = join(&store, "30", "Grace").await;
    lend(&store, &dune, &ada).await;

    // And another desk that takes the copy back and lends it to Grace after
    // this desk has read Ada's stream and before it writes
    let other_desk = async {
        run(&store, ReturnCopy { copy: dune.clone() })
            .await
            .expect("the copy is out");
        lend(&store, &dune, &grace).await;
    };
    let this_desk = RacingStore::new(&store, other_desk);

    // When this desk scans the copy as a return
    let response = execute(
        &this_desk,
        ReturnCopy { copy: dune.clone() },
        RetryPolicy::new(),
    )
    .await
    .expect("the copy is out, with Grace by now");

    // Then the second attempt found Grace and closed her loan
    assert_eq!(response.attempts(), 2);
    assert_eq!(
        history(&store, &grace).await.last(),
        Some(&LibraryEvent::LoanClosed {
            member: grace.clone(),
            copy: dune.clone(),
        })
    );

    // And Ada's loan was closed once, by the other desk
    let closed = history(&store, &ada)
        .await
        .into_iter()
        .filter(|event| matches!(event, LibraryEvent::LoanClosed { .. }))
        .count();
    assert_eq!(closed, 1);
}
// ANCHOR_END: rediscovery
