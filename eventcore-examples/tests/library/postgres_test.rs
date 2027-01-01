// ANCHOR: postgres_test
//! Chapter 8: the same commands on PostgreSQL.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::fixtures::{acquire, join, lend};
use crate::postgres_store::open_postgres;
use crate::support::history;

#[tokio::test]
async fn the_same_commands_run_on_postgres() {
    // Given a PostgreSQL database, if this environment provides one
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping the PostgreSQL test");
        return;
    };
    let store = open_postgres(&url)
        .await
        .expect("the database is reachable");

    // When the library's commands run against it. The database outlives the
    // test, so each run uses identifiers no earlier run has used.
    let run_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is past 1970")
        .as_nanos()
        .to_string();
    let copy = acquire(&store, &run_id, "Dune").await;
    let member = join(&store, &run_id, "Ada").await;
    lend(&store, &copy, &member).await;

    // Then both streams hold their two facts
    assert_eq!(history(&store, &copy).await.len(), 2);
    assert_eq!(history(&store, &member).await.len(), 2);
}
// ANCHOR_END: postgres_test
