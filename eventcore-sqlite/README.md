# eventcore-sqlite

SQLite backend for the [EventCore](https://github.com/jwilger/eventcore)
event-sourcing library, built on `rusqlite`.

## Cargo features

| Feature      | Default | What it does                                                                                                      |
| ------------ | ------- | ----------------------------------------------------------------------------------------------------------------- |
| `bundled`    | yes     | Vendors a vanilla SQLite C library through `rusqlite/bundled`. No system `libsqlite3` required.                   |
| `encryption` | no      | Enables SQLCipher with vendored OpenSSL via `rusqlite/bundled-sqlcipher-vendored-openssl` for at-rest encryption. |

The `encryption` feature pulls in native crypto code; only enable it if you
actually need encrypted databases.

> **At-rest encryption requires the `encryption` feature.** Supplying an
> `encryption_key` (via `SqliteConfig` or a `PRAGMA key` on your own
> connection) only encrypts data when the crate is built with the
> `encryption` feature. Under the default `bundled` feature (vanilla SQLite),
> the key is **silently ignored** and the database is stored in **plaintext**.

Both vendored builds include the SQLite 3.54.0 WAL fix for
[RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html).
If you link against a system library, ensure it is SQLite 3.54.0 or newer
or has the equivalent vendor patch. Updating Cargo.lock cannot patch a
system library.

To link against a system-provided SQLite
or to bring your own `rusqlite` features, disable default features:

```toml
eventcore-sqlite = { version = "1.0", default-features = false }
```

When both `bundled` and `encryption` are active, `libsqlite3-sys` links
SQLCipher (which is itself a SQLite fork) — there is no link-time conflict,
but if you want encryption without also pulling in the vanilla vendored
SQLite source, disable defaults:

```toml
eventcore-sqlite = { version = "1.0", default-features = false, features = ["encryption"] }
```

## Version compatibility with `rusqlite`

`eventcore-sqlite` is built against a specific minor version of `rusqlite`
(currently `0.44.x`). The crate re-exports `rusqlite` at its crate root so
consumers do not need to declare a separate dependency:

```rust
use eventcore_sqlite::rusqlite;

let conn = rusqlite::Connection::open_in_memory()?;
```

**Upgrading from `0.32.x`:** use the re-export above or update your direct
`rusqlite` dependency to `0.44`. The connection and error types changed
crate versions. Cargo also requires all crates linking `sqlite3` to agree
on one `libsqlite3-sys` version. If resolution fails, check other SQLite
drivers and disable unused database features (including SQLx defaults).

## Bring your own connection

For consumers that need fine-grained control over connection setup —
custom pragmas, attached databases, encryption keys configured at open
time, or pooling — use `SqliteEventStore::from_connection` (and the
matching constructor on `SqliteCheckpointStore`):

```rust
use eventcore_sqlite::{SqliteEventStore, rusqlite};

let conn = rusqlite::Connection::open("events.db")?;
// ...apply consumer-controlled pragmas here...
let store = SqliteEventStore::from_connection(conn);
store.migrate().await?;
```

The connection is taken as-is. The consumer is responsible for any pragmas
(journal mode, encryption key, etc.). If you want EventCore's default setup,
prefer `SqliteEventStore::new` with a `SqliteConfig` instead.
