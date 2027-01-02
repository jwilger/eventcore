# eventcore-memory

An in-process event store for [EventCore](https://docs.rs/eventcore) tests,
examples and prototypes. `InMemoryEventStore::new()` needs no server or
migration. Use a fresh instance for each independent test and share the same
instance between commands and projectors that should see one history.

Nothing survives a process restart. Projector leadership is local to the
store, not a lock shared between processes.

Use `cargo add --dev eventcore-memory` for a test-only dependency. On `main`
after 3.1.0, the `memory` feature of `eventcore` also exposes the store.

[API reference](https://docs.rs/eventcore-memory) ·
[Testing tutorial](https://jwilger.github.io/eventcore/tutorial/07-testing.html) ·
[Compare durable stores](https://jwilger.github.io/eventcore/how-to/choose-a-backend.html)
