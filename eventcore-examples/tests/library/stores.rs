// ANCHOR: open_sqlite
//! Opening the library's durable event store.

use std::path::Path;

use eventcore::sqlite::{SqliteConfig, SqliteEventStore, SqliteEventStoreError};

pub async fn open_sqlite(path: &Path) -> Result<SqliteEventStore, SqliteEventStoreError> {
    let store = SqliteEventStore::new(SqliteConfig {
        path: path.to_path_buf(),
        encryption_key: None,
    })?;
    store.migrate().await?;
    Ok(store)
}
// ANCHOR_END: open_sqlite
