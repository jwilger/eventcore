# eventcore-fs

A file-backed [EventCore](https://docs.rs/eventcore) store for local tools
and applications that exchange history through Git. Each append with events
creates a transaction file. One process at a time opens a store directory;
separate Git clones can accept writes independently.

A clean Git merge does not mean two lending decisions agree about the same
book. Follow the [file store guide](https://jwilger.github.io/eventcore/how-to/file-store.html)
to decide what to commit, handle conflicting histories and rebuild local
projections. Checkpoints belong to one clone, not the shared history.

Add `eventcore-fs` directly for `FileEventStore`. On `main` after 3.1.0, the
`fs` feature of `eventcore` is another option. See the
[versioned API reference](https://docs.rs/eventcore-fs) for your release.
