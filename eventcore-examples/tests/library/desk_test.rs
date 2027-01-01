// ANCHOR: imports
//! Chapter 8: the library as a program.

use crate::desk::Desk;
use crate::eventually::eventually;
use crate::fixtures::date;
// ANCHOR_END: imports

// ANCHOR: restart
#[tokio::test]
async fn the_desk_answers_from_its_tables_after_a_restart() {
    // Given a desk on an empty directory, at which a copy was lent
    let dir = tempfile::tempdir().expect("a temporary directory");
    let today = date(2026, 3, 2);
    let desk = Desk::open(dir.path()).await.expect("the desk opens");
    assert_eq!(desk.request("acquire 7 Dune", today).await, "Done.");
    assert_eq!(desk.request("join 12 Ada", today).await, "Done.");
    assert_eq!(desk.request("lend 7 12", today).await, "Done.");

    // And whose read models have caught up with the loan
    eventually(async || {
        desk.assert_running();
        desk.request("loans 12", today).await == "copy-7  due 2026-03-23"
    })
    .await;

    // When the program stops and starts again
    desk.close().await;
    let desk = Desk::open(dir.path()).await.expect("the desk reopens");

    // Then the catalog answers at once, from the tables on disk
    assert_eq!(
        desk.request("catalog", today).await,
        "copy-7  Dune  out, due 2026-03-23"
    );

    // And decisions are still made from the events on disk
    assert_eq!(
        desk.request("lend 7 12", today).await,
        "Not allowed: the copy is not on the shelf."
    );
    desk.close().await;
}
// ANCHOR_END: restart

// ANCHOR: reserves
#[tokio::test]
async fn the_desk_reserves_a_returned_copy_with_nobody_asking() {
    // Given a desk at which Ada has a copy out and Grace is waiting for it
    let dir = tempfile::tempdir().expect("a temporary directory");
    let today = date(2026, 3, 2);
    let desk = Desk::open(dir.path()).await.expect("the desk opens");
    for line in [
        "acquire 7 Dune",
        "join 12 Ada",
        "join 30 Grace",
        "lend 7 12",
        "hold 7 30",
    ] {
        assert_eq!(desk.request(line, today).await, "Done.");
    }

    // When Ada brings the copy back
    assert_eq!(desk.request("return 7", today).await, "Done.");

    // Then the automation sets it aside, and the catalog comes to show that
    eventually(async || {
        desk.assert_running();
        desk.request("catalog", today).await == "copy-7  Dune  reserved"
    })
    .await;

    // And the desk lends it to Grace and to nobody else
    assert_eq!(
        desk.request("lend 7 12", today).await,
        "Not allowed: the copy is reserved for another member."
    );
    assert_eq!(desk.request("lend 7 30", today).await, "Done.");
    desk.close().await;
}
// ANCHOR_END: reserves
