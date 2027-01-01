// ANCHOR: open_postgres
//! Opening the library's event store on PostgreSQL.

use eventcore::postgres::PostgresEventStore;

pub async fn open_postgres(url: &str) -> Result<PostgresEventStore, Box<dyn std::error::Error>> {
    let store = PostgresEventStore::new(url).await?;
    store.try_migrate().await?;
    Ok(store)
}
// ANCHOR_END: open_postgres
